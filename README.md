# Inferic

Run Codex against Qwen3.8-27B-FP8 on Nebius spot GPUs. Inferic runs the gateway and dashboard on your machine, starts a GPU worker when needed, and uses private Object Storage for checkpoints so interrupted requests can recover.

## Quick start

If someone already runs Inferic for you, sign in to their dashboard and skip to [Run Codex](#4-run-codex).

### 1. Create your gateway configuration

You’ll need Docker Compose and OpenSSL on the gateway host, a Nebius tenant with a GPU-capable project, and a public hostname that Nebius workers can reach over HTTPS. The example uses Nginx and Certbot on the gateway host. [Docker Compose installation](https://docs.docker.com/compose/install/) · [Certbot installation](https://certbot.eff.org/instructions)

Clone the first release and create your configuration.

```bash
git clone --branch v0.1.0 https://github.com/JortvD/inferic.git
cd inferic
./setup.sh https://inferic.example.com
```

Replace the example hostname with yours. The script creates a private `.env` file with a dashboard password and configuration encryption key. It preserves any existing `.env`. You can also configure these values manually using [`.env.example`](.env.example).

### 2. Start the gateway and connect it to HTTPS

Start the gateway from the Inferic checkout. The first build can take several minutes.

```bash
docker compose up --build -d gateway
```

Point the hostname from `INFERIC_ORIGIN` at the reverse proxy and allow inbound TCP ports 80 and 443. For Nginx on the gateway host, add the following to a file included in Nginx’s `http` context, such as `/etc/nginx/conf.d/inferic.conf`. Replace `inferic.example.com` with your hostname. The upstream port is `8780` by default. [Nginx WebSocket proxying](https://nginx.org/en/docs/http/websocket.html)

```nginx
map $http_upgrade $inferic_connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 80;
    # listen [::]:80;  # Enable if the hostname has an AAAA record.
    server_name inferic.example.com;

    client_max_body_size 24m;

    location / {
        proxy_pass http://127.0.0.1:8780;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $inferic_connection_upgrade;

        proxy_buffering off;
        proxy_cache off;
        gzip off;
        proxy_read_timeout 15m;
    }
}
```

With the Certbot Nginx plugin installed, test and reload Nginx, then enable HTTPS. Keep `INFERIC_ORIGIN` set to the final `https://` URL throughout setup.

```bash
sudo nginx -t
sudo systemctl reload nginx
sudo certbot --nginx --redirect -d inferic.example.com
```

If you already have an HTTPS reverse proxy, forward `/v1/*` and `/worker/*` to the gateway with WebSocket upgrades enabled and response buffering and caching disabled. Forward all paths if you enable the public dashboard.

Open [the local dashboard](http://127.0.0.1:8781) and sign in as **inferic**. Use the value of `INFERIC_DASHBOARD_KEY` in `.env` as the password.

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
- If the dashboard shows **No eligible spot offers**, check **Offers** for the reason and review your GPU hourly cap and allowed regions under **Settings → Worker**.

## Daily use

| I want to… | Where to go |
| --- | --- |
| See whether a worker is serving or starting | **Dashboard** for live charts and spot offers, **Workers** for GPU details and startup progress |
| Stop the current worker | **Workers → Current worker → Stop worker**. Active requests may be interrupted. Pending demand or a warm schedule can launch a replacement. |
| Diagnose a slow or interrupted request | **Requests** for timing across worker attempts and checkpoint activity |
| Keep a worker ready during office hours | **Settings → Worker → Warm schedule** |
| Set price and placement rules | **Settings → Worker** for the GPU price cap, allowed regions, performance scores, and temporary offer penalties |
| Improve cost estimates | **Settings → Worker → Cloud cost rates** for disk, object storage, and transfer rates |
| Manage credentials for a client | **Keys** to generate a named key, see its usage and estimated cost, or revoke it |

Eligible spot offers are ranked by performance score per dollar. Each failed or preempted worker lowers its offer’s base score by 5% for 24 hours by default. Penalties add up and expire independently. Gateway admission and worker capacity limits are configurable from the same **Worker** settings.

Before shutting down or upgrading, select **Settings → Worker → Drain and pause** and wait for **Paused**, then stop or rebuild the gateway. Select **Allow launches** after it comes back. Keep the configuration encryption key with any backup of the Compose volume. The volume holds the gateway database and encrypted Nebius configuration. A gateway restart signs dashboard users out.

## Persistent Codex profile

For repeated use or `codex exec`, copy [`inferic.config.toml`](deploy/inferic.config.toml) and [`inferic.models.json`](deploy/inferic.models.json) into your Codex configuration directory, normally `~/.codex`. In the profile, set `model_catalog_json` to the catalog’s absolute path and `base_url` to the inference URL from your dashboard.

Generate a named key under **Keys**, set it as `INFERIC_API_KEY` in the shell, and run `codex -p inferic` or `codex exec -p inferic "Describe this repository"`. Regular keys can opt into revocation after 24 hours of inactivity. Revoking a key prevents new requests and lets accepted requests finish.

## Benchmarks

Open **Settings → Benchmarks** while a worker is idle and ready. Simple and Deep runs target 30 and 120 minutes, respectively. A run reserves the worker and restores the original serving profile after testing. The run page offers JSON summaries, CSV comparisons, and compressed JSON Lines evidence.

The authenticated dashboard API uses `POST /api/benchmarks` with `{"mode":"simple"}` or `{"mode":"deep"}`. Use `GET /api/benchmarks` to list runs, `GET /api/benchmarks/{id}` for details, and `POST /api/benchmarks/{id}/cancel` to cancel a run. Read committed events from `GET /api/benchmarks/{id}/events?after=<cursor>&kind=<kind>` and advance to the returned `next_cursor`. Use `GET /api/benchmarks/{id}/export?format=evidence` to export a fixed evidence snapshot. The export also accepts `json` and `csv`.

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

Send `Inferic-Checkpoint-Policy: auto`, `recompute`, or `import` on a Responses POST. Auto uses observations from the same GPU platform and model revision to compare predicted import and prefill times. Failed or incompatible GPU checkpoint imports fall back to prefix recomputation.

## Development

- Gateway and worker code live in [`crates/gateway`](crates/gateway) and [`crates/worker`](crates/worker). Nebius support is in [`crates/nebius`](crates/nebius), and provider interfaces are in [`crates/provider`](crates/provider).
- The worker uses a [patch against vLLM 0.34.0](crates/worker/vllm-checkpoints.patch) for token checkpoints and Responses parsing.
- `cargo test --workspace --locked` runs the Rust test suite. `cargo clippy --workspace --all-targets --locked -- -D warnings` checks the workspace.
- `npm ci --prefix web && npm run build --prefix web` builds and type-checks the dashboard.
- `cargo test --locked real_codex_exec_recovers_with_inline_image_input -- --ignored` runs the local Codex CLI with simulated workers.
- See the [live qualification checklist](deploy/qualification.md) for GPU and recovery checks.

## License

Inferic is licensed under the [Apache License 2.0](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md) for the vLLM patches and bundled tokenizer.
