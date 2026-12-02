# Inferic

Inferic is a Rust workspace and React dashboard for serving Codex through Qwen on Nebius spot GPUs.

## Repository map

- `crates/gateway` owns the Responses API, worker lifecycle, SQLite state, and dashboard API.
- `crates/worker` serves inference with the pinned vLLM runtime and manages checkpoints. `crates/protocol` defines the gateway–worker wire format.
- `crates/provider` defines cloud interfaces. `crates/nebius`, `crates/installer`, and `crates/artifacts` handle provisioning, setup, and pinned artifacts.
- `web/src` contains the dashboard. `deploy/` contains the Codex profile and live qualification checklist.

## Development

- Keep changes focused and preserve existing user edits. Reuse existing code and dashboard components.
- When changing APIs or settings, check both callers and defaults for existing installations. For streaming or lifecycle changes, check cancellation, retries, and cleanup.
- Keep credentials and real user request content out of logs, fixtures, and commits. The user operates production. Use local fixtures for verification.
- Update `CHANGELOG.md` under **Unreleased** for user-visible changes. Update `README.md` when operator steps change.

## Verification

- Start with `cargo test -p inferic-gateway --locked` or `cargo test -p inferic-worker --locked`, as relevant. Use `cargo test --workspace --locked` for cross-crate changes.
- Check Rust formatting with `cargo fmt --all -- --check`. Build and type-check dashboard changes with `npm run build --prefix web` after installing dependencies with `npm ci --prefix web` if needed.
- For Codex streaming changes, run `cargo test -p inferic-gateway --locked real_codex_exec -- --ignored` with the Codex CLI installed. Report any verification still pending.

## Git and GitHub

- Commit each logical group of related changes separately. Keep unrelated work out of each commit.
- Before pushing or making any change on GitHub, ask for explicit approval unless the user has already granted it for that action and target. Name the action, target, and effect, then wait for approval. This includes pull requests, issues, comments, workflows, and releases.
- Get explicit approval before creating, moving, or deleting local refs outside ordinary commits or rewriting history. Read-only inspection, ordinary fetches, safe checkouts of existing refs, and fast-forward-only pulls are allowed.
