# Nebius qualification

Use the normal operator install form and the Codex profile supplied with the repository. Keep the gateway and named Cloudflare Tunnel running for the entire test. Run in a disposable checkout so Codex can make a small edit without affecting active work.

## Connectivity

- Check that an unauthenticated `GET /v1/models` on the public hostname returns 401. Confirm the admin API appears only on the Mac dashboard port.
- Run a Codex text prompt and an inline PNG prompt through the named tunnel. Ask Codex to read a local file and apply a small change. Confirm the edit happens once and the result is included in the next inference request. Use `/compact` from an interactive Codex session and confirm the session can continue.
- During a controlled worker outage, confirm that SSE heartbeat comments reach the client every ten seconds and the original stream stays open.

## Placement and cold startup

- Record the eligible offers before each launch and check the chosen hourly price against the dashboard. Confirm the GPU remains stopped before the first inference request and is deleted after the idle timeout.
- Run at least three cold starts with empty guest disks. Capture first output latency, boot and allocation time, download throughput, verification, image import, startup, and readiness probes. Compare worker regions inside and outside the bucket's region.
- Verify over-cap and unavailable offers fall through to the next eligible project or produce a capacity wait. Let one capacity wait run to the ten-minute deadline.

## Preemption and recovery

- While Codex is streaming, stop the active GPU VM from the Nebius console. Repeat before first output, mid-text, mid-reasoning, during streamed tool arguments, and with multiple turns in flight.
- Where multiple GPU types or regions qualify, arrange a price or capacity difference that causes the replacement to use a different GPU or region. Confirm the second worker reads the same manifest, the original Codex stream continues, and the client receives each text fragment or completed tool call once.
- Record at least three time-to-resume measurements using the dashboard's recovery timing. Compare against the three-minute cold-start and one-minute recovery targets. Record capacity waits separately from artifact and engine startup phases.
